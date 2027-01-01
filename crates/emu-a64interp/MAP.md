# crates/emu-a64interp: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The interpreter of simee's own arm64 CPU (#6227, #6230) for EL0 and EL1, `no_std`, no `unsafe`: `step` runs the
instruction at the PC and takes what exception comes of it. Built: integer instructions and CRC32, loads and stores
with exclusives and LSE atomics, branches, system instructions and registers, exceptions, stage 1 translation with a
software TLB, floating point and Advanced SIMD with the extensions the ID registers offer. Not built: breakpoints,
watchpoints and single step, SError.

- `atomic.rs` (exclusives, ordered accesses, compare-and-swap and the other atomics)
- `crc.rs` (CRC32 and CRC32C of a register's bytes, by table)
- `crypto.rs` (AES, SHA-1, SHA-2, SHA-3, SM3 and SM4)
- `float.rs` (IEEE arithmetic in integers as the manual's pseudocode has it: `FPCR`'s modes, `FPSR`'s flags, BFloat16)
- `fp.rs` (`CPACR_EL1`'s trap, where each floating point and Advanced SIMD instruction goes, and the scalar ones)
- `integer.rs` (data processing on general registers, the flags)
- `lib.rs` (`Env`, what a CPU reaches outside itself; `Step`; `step`; branches)
- `memory.rs` (the loads and stores that aren't atomic)
- `mmu.rs` (`Mmu`: the software TLB over `emu-a64walk` (4 KiB pages by page number, larger ones in a small list), the recent translations, the last fetch's page and the decoded words (by address, with the unit that runs each) kept between instructions, alignment, aborts, access to memory by virtual address)
- `probe.rs` (for a sampling profiler: reads by virtual address with no exception, and an instruction word's kind)
- `system.rs` (hints, barriers, `MRS`, `MSR`, cache, TLB and address translation instructions, and what EL0 may do)
- `tests.rs` (unit tests; `tests/` has one file for each group, and hand-assembled programs; `tests/ips.rs` and `tests/ips/` are the instructions-a-second benchmark: kernel-like programs in `.S` files, assembled into `programs.rs` by `scripts/a64-ips-asm.py`, whose end state each run checks, and `scripts/a64-ips-compare.sh` measures against another ref)
- `vector.rs` (Advanced SIMD on integers, moves between lanes, and the dispatch of vector instructions)
- `vector_float.rs` (Advanced SIMD on floating point and BFloat16, and the conversions)
- `vector_memory.rs` (loads and stores of V registers, `LD1` to `LD4` and `ST1` to `ST4`)
