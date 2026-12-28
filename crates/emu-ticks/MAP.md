# crates/emu-ticks: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The x86 board's timer arithmetic, for every register value a guest sets and any uptime, with no
I/O, no clock and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves
it (docs/verification.md). `emu-vmm`'s `x86::hpet`, `x86::pit`, `x86::pm` and `x86::pio` hold the
registers and the clock.

- `lib.rs` (`ns_to_ticks` and `ticks_to_ns`; `pm_timer`; `hpet_counter`, `hpet_passed`, `hpet_next` and `hpet_deadline`; `pit_count`, `pit_out`, `pit_periods` and `pit_deadline`; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs, and the HPET and PIT against a tick by tick count)
