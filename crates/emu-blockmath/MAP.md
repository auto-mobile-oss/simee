# crates/emu-blockmath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The block arithmetic of sparse images and ext4, with no I/O and no dependencies, so Charon and
Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). `emu-sparse`'s
`zero_runs` and `emu-ext4`'s formatter, reader and editor call it before they punch a hole, set a
bitmap bit or follow an extent.

- `lib.rs` (`scan_block` and `close_run`, the zero-run scanner; `bit`, a bitmap bit; `group_span`, a block group's blocks; `free_run`, the search for free blocks; `extent_len`, `extent_unwritten`, `extent_start` and `leaf_run`, an extent tree's leaf entries; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
