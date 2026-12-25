---
kind: fixed
---
Android 11 (API 30) devices on `emu` have a network: the emulator now answers the DHCP request those images make on `eth0`, with the same 10.0.2.15 the stock emulator gives. Without it the guest had no IPv4 address, so nothing on it reached the internet or the host.
