---
kind: fixed
---
EROFS editing: an image whose inode numbers, superblock, xattrs or directory names are out of
range is refused with an error where the editor panicked or wrote a wrong offset (an inode number
near 2^64, a sibling's labels too big for a new file's header, a metadata area past the new blocks,
a directory name at the end of a 64 KiB block). The editor's address arithmetic is proved in Lean
with Aeneas (`emu-erofsmath`).
