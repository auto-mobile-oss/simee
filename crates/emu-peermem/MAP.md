# crates/emu-peermem: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

What somebody else may say about memory, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s `virtio::blob_window`
calls `round_up` and `fits_file` for the size of a blob's descriptor. The rest checked the vhost-user
and vfio-user peers `emu` had while QEMU could run its guests (up to v0.6.0); nothing calls it now.

- `lib.rs` (`region_ok`, a memory table region; `translate`, a frontend range to a guest address; `ring_lens`, a split ring's sizes; `fits_file` and `access`; `covered`, a region inside a mapped span; `round_up`, to the host page; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
