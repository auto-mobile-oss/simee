---
kind: fixed
---
adb's wire framing is proved in Lean with Aeneas (`crates/emu-adbframe`): a message header is
accepted exactly when its magic matches, payload lengths are capped and never read past the buffer,
and the payload checksum is the sum of its bytes. A `shell,v2` packet's length is now counted in 64
bits, so its largest length no longer overflows a 32-bit `usize` (the website's wasm build).
