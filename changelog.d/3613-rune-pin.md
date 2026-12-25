---
kind: changed
---
The desktop and the website build on Rune's `dev` of 2026-12-22 (#3613). Rune now has its own window, GPU, text and
accessibility code in place of winit, wgpu and AccessKit, so the desktop locks 374 packages instead of 682. A headless
`--video` can blend subframes for motion blur (`--shutter N`).
