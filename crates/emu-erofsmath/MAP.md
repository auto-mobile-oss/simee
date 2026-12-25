# crates/emu-erofsmath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The address arithmetic of EROFS editing, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). `emu-ext4`'s `erofs` editor
calls it before it reads or stages a byte of an image.

- `lib.rs` (`layout`, the superblock's block size, metadata and xattr areas and the free blocks; `inode_at` and `new_nid`, inode slots; `read_range`, `block_range` and `staged_piece`, a read by block; `write_piece`, a write by block; `alloc_range`, `data_block` and `new_inode`, a new file's blocks; `inline_tail` and `data_start`, a file's data; `shared_xattr_at`, `shared_id` and `inline_entry`, xattr bodies; `dir_entries`, `dir_name_span`, `dir_step` and `dir_name_at`, directory blocks; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
