---
kind: fixed
---
Android: `observe`, `hit_test`, device settings and the Compose inspector work again on an emulator that was stopped right after simee pushed a helper to it. The helper was left with 0 bytes, taken as present, and every later call failed.
