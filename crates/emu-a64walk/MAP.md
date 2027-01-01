# crates/emu-a64walk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A software AArch64 CPU's EL1&0 stage 1 address translation, with no I/O and no dependencies, so
Charon and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). Guest memory
is behind the `Memory` trait, which the walk only reads. For simee's arm64 translator (#6228);
nothing calls it yet.

- `lib.rs` (`walk`, and its parts: `start` picks TTBR0 or TTBR1 and the first level, `step` follows one descriptor, `allows` checks an access against a page's permissions, `syndrome` builds ESR_EL1; `Translation`, the register bits a walk reads)
- `stale.rs` (`Stale`, the user address ranges that TLBIs named since a slow copy of the translations, the native stubs, was brought up to date: bounded, never less than was dropped)
- `tests.rs` (unit tests, each rule with the manual's section)
- `tlb.rs` (`lookup` and `flush` over a slice of cached pages; `drops`, which entries a TLBI operation takes; `operand`, what a TLBI register names)
