# crates/emu-elfmath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The arithmetic of loading an Android library into host ART (#5573): what the file's own numbers
may make a loader map, write, run and patch, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). Nothing calls it yet: the
loader that will is #5573's.

- `arm64.rs` (`branch` and `branch_target`, a `b` and where it lands; `thread_pointer_read`, the instructions that read `TPIDR_EL0`)
- `image.rs` (`Segment` and `plan`, the PT_LOADs in 16 KB pages, none both writable and executable; `kind_at`, `table` and `code`, what a range of the image is; `segment_kind`, `fits`, `page_down`, `page_up`)
- `jni.rs` (`arguments` and `in_registers`: a signature's arguments, and whether Apple's and Android's calls agree on them)
- `lib.rs` (what is proved, and the exports)
- `relocate.rs` (`writes`, where a relocation may write; `RelrWalk`, a DT_RELR table's addresses; `symbol`, `name` and `entry`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs and one real library's headers)
