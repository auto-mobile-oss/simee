# crates/emu-ext4: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the native ext4 formatter for first-boot userdata

- `erofs.rs` (a file added to an existing EROFS as block writes laid over it: new blocks past the filesystem in a range the caller says is free, the directory rewritten sorted, the superblock's checksum kept, the image only read; a test-image builder; #2279).
- `read.rs` (one file out of an ext4 image: extents, hashed directories, bounds-checked) and `edit.rs` (a file or directory added to an existing ext4 as block writes laid over it, checksums and hashed directories kept, the image only read; #713). `crates/emu-fdt` — the device tree writer.
