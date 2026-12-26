---
kind: fixed
---
Android API 35 devices on a Mac no longer freeze, with a black or unchanging screen, once the Mac's apps and other devices
keep about 2,000 Metal events between them: macOS gives out events a Metal 4 queue can't signal, and `emu` now passes over them (#5215).
