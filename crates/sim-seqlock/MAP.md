# crates/sim-seqlock: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs`: the frame ring slot's seqlock steps (`begin_write`, `end_write`, the reader's two fences) shared by the display server, the client and the loom model in `tests/ring.rs`.
