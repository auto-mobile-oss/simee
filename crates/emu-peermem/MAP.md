# crates/emu-peermem: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

What a vhost-user or vfio-user peer may say about memory, with no I/O and no dependencies, so
Charon and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s
`vhost_user` calls it for each memory table region, ring address and RAM mapping, and `vfio_user`
for each region access.

- `lib.rs` (`region_ok`, a memory table region; `translate`, a frontend range to a guest address; `ring_lens`, a split ring's sizes; `fits_file` and `access`; `covered`, a region inside a mapped span; `round_up`, to the host page; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
