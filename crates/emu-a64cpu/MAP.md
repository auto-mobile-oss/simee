# crates/emu-a64cpu: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

One arm64 vCPU at EL0 and EL1 as data, for simee's own arm64 CPU (#6227, #6230). Nothing runs an instruction
here, and there is no I/O and no `std`. `emu-a64interp` works on it.

- `exception.rs` (`Exception` with its ESR_EL1 syndromes, entry through VBAR_EL1 and ERET)
- `id.rs` (what the ID registers, `CTR_EL0` and `DCZID_EL0` read: the features the interpreter has and no others)
- `lib.rs` (what is exported, and which manual the rules cite)
- `reg.rs` (the 16-bit number `MRS` and `MSR` name a system register by, and the numbers of the registers here)
- `state.rs` (`CpuState`: general registers, both stack pointers, `Pstate`, the exclusive monitor, the system registers, the floating point registers)
- `tests.rs` (unit tests of exception entry, return and the ID registers)
