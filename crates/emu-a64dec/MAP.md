# crates/emu-a64dec: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A64 decoding for simee's own arm64 CPU emulator (#6227, #6229), written here, `no_std`, no dependencies.
docs/research/arm64-coverage.md has why it is our own, what an Android image contains and how it was checked.

- `branch.rs` (branches, exception generating and system instructions, hints and barriers)
- `feature.rs` (`Feature`: the architecture extension of each instruction, for who decides what a guest is offered)
- `fp.rs` (scalar floating point, its conversions with general registers, and the 8-bit immediates)
- `int.rs` (data processing on general registers, pointer authentication and CRC32; the bitmask immediates)
- `lib.rs` (`decode` of one word to `Insn`: `Op` and `Args`, `Reg` with ZR and SP apart, `Addr`, one shape for every address; control flow and flags)
- `mem.rs` (loads and stores: every address form, pairs, exclusives, atomics, SIMD structures)
- `op.rs` (`Op`: one name per operation, aliases left out)
- `simd.rs` (Advanced SIMD on vectors and scalars, and the cryptographic instructions)
- `tests.rs` (unit tests, random words included)

Outside `src/`: `tests/llvm.rs` holds one word of every form to LLVM's reading of it, operands included
(`tests/llvm.tsv`; `tests/text/` writes an `Insn` as LLVM does). `examples/a64_coverage/` reads an installed
system image and counts, and compares with LLVM and `yaxpeax-arm`.
