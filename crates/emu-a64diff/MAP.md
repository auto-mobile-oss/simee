# crates/emu-a64diff: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Not published. Runs the same instructions on the host's CPU and on `emu-a64interp` from the same random state and
compares every bit (arm64 hosts only, Linux and macOS; elsewhere the tests are empty). A form the host lacks is left
out and named.

- `tests/host.rs`: integer data processing written as assembly.
- `tests/host_general.rs`: random words of every general data processing, load, store (each address form), ordered,
  `CASP` and atomic group the decoder knows.
- `tests/host_fp.rs`: the same for floating point and SIMD, vector loads and stores among them, from random V
  registers, `FPCR`, `FPSR`, flags and memory.
- `tests/host_flow.rs`: exclusives in their sequences, branches, PC-relative forms, the system instructions EL0 may
  run, and some it may not.
- `tests/common/mod.rs`: the seed, the page of host code, the guest's memory, the host's features.

`A64DIFF_SEED` and `A64DIFF_ROUNDS` change which cases and how many; each test prints both. What the two CPUs may
differ on is allowed where it arises and says why: `FPCR` and `FPSR` bits that are RES0 on the CPU offered, `FJCVTZS`'s Z flag
for a flushed denormal, and nothing else. `.github/workflows/a64-diff-nightly.yml` runs it on a Linux arm64 runner and
a Mac each night (simee#6231).

Not compared: `SVC`, `BRK`, `WFI`, `WFE`, the counters and ID registers, the pointer authentication hints, `SP` as an
operand, misaligned ordered and atomic accesses, and what EL1 does.

- `lib.rs` (nothing: the comparisons are under `tests/`)
