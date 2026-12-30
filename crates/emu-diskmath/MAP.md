# crates/emu-diskmath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A virtual disk's range arithmetic, the values a guest picks in a virtio-blk request, with no I/O
and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). `emu-vmm`'s `disk` and `virtio::blk` call it for every bound they check and
every chunk they slice.

- `lib.rs` (`range_end`, the disk's one bounds check; `sector_offset`; `dwz_segment`, one DISCARD or WRITE_ZEROES segment; `piece`, the part of a range inside one chunk; `aligned_interior`, the block-aligned middle of a range a hole is punched over; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
