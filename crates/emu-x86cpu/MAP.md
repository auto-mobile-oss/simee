# crates/emu-x86cpu: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

One x86-64 vCPU as data, for simee's own CPU translator (#4827, docs/design/x86-translator.md
section 8). Nothing runs an instruction here, and there is no I/O and no `std`.

- `control.rs` (the bits of CR0, CR4, EFER and RFLAGS; `set_cr0`, `set_cr3`, `set_cr4` and `set_efer`, which refuse a write with the manual's #GP; `popf_mask`)
- `exception.rs` (`Exception` with a constructor for each vector, `Event`)
- `lib.rs` (what is exported, and which manuals the rules cite)
- `mode.rs` (`cpl`, `code_size`, `paging` for the page walk, and `code_mode`: `CodeMode`, everything besides the bytes that decides what a block is translated to)
- `model.rs` (`CpuModel`: the CPUID table of the CPU an Android guest is offered, its topology for each vCPU, and the CR4 and EFER bits that follow from it)
- `msr.rs` (MSR numbers, and what the fixed ones read: `ARCH_CAPABILITIES`, `MISC_ENABLE`, the PAT after reset)
- `offset.rs` (where generated code finds each field of `CpuState`)
- `state.rs` (`CpuState` and its parts in a C layout; the state after RESET)
- `tests.rs` (unit tests, each rule with the manual's section)
