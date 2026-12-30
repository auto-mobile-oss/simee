# crates/emu-a64diff: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Not published. Runs the same instruction on the host's CPU and on `emu-a64interp` from the same random state and
compares every bit (arm64 hosts only; elsewhere the tests are empty). Integer instructions are written as assembly in
`tests/host.rs`. `tests/host_fp.rs` (macOS) runs random words of every vector operation, shape and size the decoder
knows, from random V registers, `FPCR`, `FPSR`, flags and memory; `A64DIFF_ROUNDS` and `A64DIFF_SEED` change how many
and which. A small first piece of simee#6231.

- `lib.rs` (nothing: the comparisons are under `tests/`)
