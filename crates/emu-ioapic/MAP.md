# crates/emu-ioapic: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The x86 I/O APIC's register decoding and per-input delivery rules, every register of which the guest
writes, with no I/O and no dependencies, so Charon and Aeneas translate it to Lean and `verify/`
proves it (docs/verification.md). `emu-vmm`'s `x86::ioapic` keeps the inputs and the lock, and sends.

- `lib.rs` (`Pin`, one input's redirection entry, line and pending bit; `register`, `half` and `write_half` for the guest's accesses; `set_line`, `eoi` and `service`, which say when an input sends; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on every state of the bits that matter)
