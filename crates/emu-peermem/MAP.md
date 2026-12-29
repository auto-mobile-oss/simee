# crates/emu-peermem: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Whether a mapping fits the file behind it, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s `virtio::blob_window`
calls it for the size of a blob's descriptor.

- `lib.rs` (`fits_file`, a range within a file; `round_up`, to the host page; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
