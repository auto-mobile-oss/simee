---
kind: fixed
---
`emu` on Linux now checks that a graphics buffer is as long as the mapping the guest asks for, and refuses the mapping if it isn't, on its own x86 board and in software mode. On its own x86 board, lavapipe's guest-visible memory no longer goes through `/dev/udmabuf`, which by default refuses a buffer over 64 MiB, and a buffer that couldn't be unmapped at a reset no longer keeps the last boot's graphics contexts (#5053).
