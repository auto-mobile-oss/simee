# crates/emu-rammap: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Which guest addresses are RAM, for every address and length a guest picks, and where the x86 loader
puts a kernel, for every header, with no I/O and no dependencies, so Charon and Aeneas translate it
to Lean and `verify/` proves it (docs/verification.md). `emu-hvf`'s `GuestRam` and `emu-vmm`'s
`x86::boot` hold the memory and use only what it returns.

- `lib.rs` (`ram_offset`, a device's bounds check; `split`, RAM around a hole; `e820`, the x86 board's memory map; `load_addr`, `kernel_need`, `kernel_end` and `initrd_addr`, where the loader puts things; `stub_page`, what a native arm64 stub may map of a guest's page, #6234; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
