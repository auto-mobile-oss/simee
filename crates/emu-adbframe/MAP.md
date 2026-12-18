# crates/emu-adbframe: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

adb's wire framing, with no I/O and no dependencies, so Charon and Aeneas translate it to Lean and
`verify/` proves it (docs/verification.md). `emu-proto`'s `adb_wire` calls it in its message,
`shell,v2` and `sync:` decoders before it slices what a device sent.

- `lib.rs` (`magic_ok`, a header's magic; `framed`, where a message, shell packet or sync reply ends, its length capped; `sum_byte` and `checksum_ok`, the payload checksum; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
