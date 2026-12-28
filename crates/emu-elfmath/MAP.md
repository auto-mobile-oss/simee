# crates/emu-elfmath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The arithmetic of loading an Android library into host ART (#5573): what the file's own numbers
may make a loader map, write, run and patch, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). `emu-elfload` calls it.

- `arm64.rs` (`branch` and `branch_target`, a `b` and where it lands; `foreign`, the instructions that read or write `TPIDR_EL0` or call the kernel)
- `bytes.rs` (`u32_at` and `u64_at`, a file's numbers; `hash_symbols` and `gnu_symbols`, how many symbols a hash table says there are; `strings_end`)
- `image.rs` (`Segment` and `plan`, the PT_LOADs in 16 KB pages, none both writable and executable; `kind_at` and `code`, what a range of the image is; `segment_kind`, `fits`, `page_down`, `page_up`)
- `jni.rs` (`arguments` and `in_registers`: a signature's arguments, and whether Apple's and Android's calls agree on them; `Reader` and `packed`, where Apple puts those on the stack)
- `layout.rs` (`Layout`: what of an image a loader may copy, protect, write and run, each answer a type that nothing else makes)
- `lib.rs` (what is proved, and the exports)
- `relocate.rs` (`RelrWalk`, a DT_RELR table's addresses; `PackedWalk`, the relocations of Android's own packed table)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs and one real library's headers)
