---
kind: fixed
---
ext4: the reader and editor refuse an extent leaf entry that is empty, starts before the previous
entry's end or maps blocks past the filesystem, as the kernel does, so a corrupt image can't send
an edit into another file's blocks. The zero-run scanner `compact` punches, the bitmap bits, block
groups, free-block search and extent checks are proved in Lean with Aeneas (`emu-blockmath`).
