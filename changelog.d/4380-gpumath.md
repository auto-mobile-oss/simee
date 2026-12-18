---
kind: fixed
---
virtio-gpu scanouts checked and proved with Aeneas (#4380): a guest could name a `SET_SCANOUT_BLOB`
of any width, height and stride, and the next flush allocated `stride * height` bytes for it (up
to 16 EiB, aborting the emulator) or handed the renderer a buffer shorter than its rows; a 2D
scanout wider than 2^30 pixels overflowed `width * 4`. `SET_SCANOUT` and `SET_SCANOUT_BLOB` now
answer `ERR_INVALID_PARAMETER` past 16384 pixels a side, 1 GiB or a stride shorter than a row,
and `verify/` proves in Lean that the check never panics and that every row fits the buffer
(docs/verification.md).
