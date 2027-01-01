# crates/emu-a64math: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The arithmetic simee's arm64 translator rests on, with no I/O and no dependencies, so Charon and Aeneas translate it to
Lean and `verify/` proves it (docs/verification.md). `emu-a64gen` calls it.

- `field.rs` (the signed word offsets of `B`, `B.cond`, `CBZ`, `ADR` and `TBZ`: `branch26`, `branch19` and `branch14` refuse what their bits don't hold, `unbranch*` read a field back)
- `jumps.rs` (the jump cache's entry for an address and what an empty entry holds)
- `lib.rs` (who calls what, and what is proved)
- `tests.rs` (unit tests: the properties the Lean proofs state, on sampled inputs)
- `tlb.rs` (the software TLB's slot for an address, what an empty slot holds and the check `passes`)
