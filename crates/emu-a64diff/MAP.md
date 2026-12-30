# crates/emu-a64diff: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Not published. Runs the same integer instruction on the host's CPU and on `emu-a64interp` with random registers and
flags, and compares (arm64 hosts only; elsewhere the test is empty). A small first piece of simee#6231.

- `lib.rs` (nothing: the comparison is `tests/host.rs`)
