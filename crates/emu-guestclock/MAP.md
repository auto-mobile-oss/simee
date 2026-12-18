# crates/emu-guestclock: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The guest clock's schedule (frozen, stepped and rated guest time over the host counter), with no
I/O and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). `emu-proto`'s `guest_time::GuestTime` keeps a `Schedule` and calls it for
every reading, release and deadline.

- `lib.rs` (`Schedule`: `guest_at`, `holds_at`, `next_change`, `host_reaching`; `guest_quantum`, `reanchor`, `release_offset`, and the saturating helpers they share; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
