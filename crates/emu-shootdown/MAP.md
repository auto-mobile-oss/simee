# crates/emu-shootdown: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs`: `Shootdown`, a mailbox for each vCPU with what it was asked to do and how far it has got; `tests/handshake.rs` is its loom model.
