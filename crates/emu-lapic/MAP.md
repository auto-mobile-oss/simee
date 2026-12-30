# crates/emu-lapic: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

An x86 local APIC for a software CPU, every register of which the guest writes, with no I/O, no clock
and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). Its caller keeps one per vCPU and routes what comes out of it.

- `bits.rs` (the 256-bit IRR, ISR and TMR: `set`, `clear`, `test` and `highest`, the search behind every priority)
- `ipi.rs` (`decode`: what an ICR write sends, as an `Ipi` with its `Delivery` and `Target`; `message_destination` widens an 8-bit destination)
- `lib.rs` (`Lapic`: the xAPIC page and x2APIC MSRs, `accept` and `raise` for interrupts coming in, `pending`, `acknowledge` and `eoi`, destination matching, `IA32_APIC_BASE`, INIT, and the timer's interrupt; tests in `tests.rs`)
- `regs.rs` (`Reg`: which register an offset or an MSR names, and the bits of each the guest may write)
- `tests.rs` (unit tests: the manual's rules on sampled states, every page offset and every x2APIC MSR)
- `timer.rs` (`Timer`: the count and the TSC deadline as arithmetic over the caller's `Time`: `advance`, `next_expiry`, `current`)
