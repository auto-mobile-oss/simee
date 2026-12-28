---
kind: fixed
---
A sleeping x86_64 guest on Linux wakes on time for an alarm that a short `clock step`, a `resume` or a new clock rate brought closer; it could be up to 1 s late (#5550). `-dry-run` now says when the guest can't sleep because the boot would use QEMU's board.
