# crates/emu-gpumath: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

virtio-gpu's scanout geometry, which the guest picks, with no I/O and no dependencies, so Charon
and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s
`virtio::gpu` checks every scanout the guest sets with it and sizes every flush's buffer from it.

- `lib.rs` (`scanout_layout`: a scanout's stride and buffer length, or `None` past `MAX_SIDE`, `MAX_SCANOUT_BYTES` or a stride shorter than a row; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
