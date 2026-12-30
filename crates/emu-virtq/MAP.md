# crates/emu-virtq: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The guest-controlled arithmetic of a split virtqueue, with no guest memory and no dependencies, so
Charon and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s
`virtio::queue` calls it for every ring address and every descriptor it follows.

- `lib.rs` (ring addresses (`desc_addr`, `avail_slot`, `used_elem`, `used_event_addr`, `avail_event_addr`), `need_event` (the event-idx rule), and `Walk`, the bounded descriptor-chain walk shared by direct and indirect tables; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
