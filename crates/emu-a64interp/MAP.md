# crates/emu-a64interp: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The interpreter of simee's own arm64 CPU (#6227, #6230) for EL0 and EL1, `no_std`, no `unsafe`: `step` runs the
instruction at the PC and takes what exception comes of it. Built: integer instructions and CRC32, loads and stores
with exclusives and LSE atomics, branches, system instructions and registers, exceptions, stage 1 translation with a
software TLB. Not built: floating point and Advanced SIMD (`fp.rs`), breakpoints, watchpoints and single step, SError.

- `atomic.rs` (exclusives, ordered accesses, compare-and-swap and the other atomics)
- `fp.rs` (where floating point and Advanced SIMD go: for now each is reported as unimplemented)
- `integer.rs` (data processing on general registers, the flags)
- `lib.rs` (`Env`, what a CPU reaches outside itself; `Step`; `step`; branches)
- `memory.rs` (the loads and stores that aren't atomic)
- `mmu.rs` (`Mmu`: the software TLB over `emu-a64walk`, alignment, aborts, access to memory by virtual address)
- `system.rs` (hints, barriers, `MRS`, `MSR`, cache, TLB and address translation instructions, and what EL0 may do)
- `tests.rs` (unit tests; `tests/` has one file for each group, and hand-assembled programs)
