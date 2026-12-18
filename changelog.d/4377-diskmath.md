---
kind: added
---
virtio-blk's bounds proved with Aeneas (#4377): the disk's range arithmetic moved into
`simee-emu-diskmath`, and `verify/` proves in Lean that every bounds check accepts exactly the
ranges inside the disk, that DISCARD and WRITE_ZEROES segments stay inside its whole sectors,
that the chunk loops of ephemeral and shadowed disks stay in bounds and cover exactly the range
asked for, and that a punched hole frees nothing outside it (docs/verification.md).
