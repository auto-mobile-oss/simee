---
kind: fixed
---
`emu` checks more of what its GPU device and the renderer share: a graphics connection's render thread ends before the memory of its ring goes, a context or a ring that is live isn't made again, a blob is whole pages, and at a reset guest RAM stays until the renderer has finished with it (#5053).
