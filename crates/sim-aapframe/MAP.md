# crates/sim-aapframe: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Android Auto's frame lengths and message reassembly bounds, with no I/O and no dependencies, so
Charon and Aeneas translate them to Lean and `verify/` proves them (docs/verification.md).
`sim-aap`'s `frame` module calls it before it slices a frame the phone sent or grows a message.

- `lib.rs` (`has_total` and `frame_end`, where a frame ends; `start`, whether a first frame's message is admitted; `more`, whether a later frame keeps the message inside its announced size; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
