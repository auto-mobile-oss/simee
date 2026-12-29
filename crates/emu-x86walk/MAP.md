# crates/emu-x86walk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A software x86-64 CPU's address translation in long mode, with no I/O and no dependencies, so Charon
and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). Guest memory is
behind the `Memory` trait. simee's own CPU (`emu-x86soft`, #4827) and `emu-vmm`'s `profile::x86` call it.

- `lib.rs` (`walk`, the 4-level and 5-level page walk, and its parts: `step` follows one table entry, `allows` checks an access against a page's rights, `fault_code` builds the error code; `Paging`, the register bits a walk reads)
- `tests.rs` (unit tests, each rule with the manual's section)
- `tlb.rs` (`lookup` and `flush` over a slice of cached pages; `drops`, which entries an invalidation takes; `invlpg`, `invpcid`, `mov_cr0`, `mov_cr3` and `mov_cr4`, what each instruction invalidates)
