---
kind: fixed
---
Bluetooth stays up on the API 34 Automotive image (#5287). It crashed and restarted at random,
because `emu`'s built-in Bluetooth controller refused vendor commands with an event Android 14
misreads. It now refuses them the way the stock emulator does.
