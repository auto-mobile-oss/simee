# crates/emu-vsockcredit: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

virtio-vsock's credit accounting, whose counters the guest sets, with no I/O and no dependencies,
so Charon and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md).
`emu-vmm`'s `virtio::vsock` calls it for every credit it computes and every packet it sizes.

- `lib.rs` (`in_flight`, `tx_credit`, `send_len`: what the host may send; `rx_fits`: whether the guest stayed inside the credit it was given; `forwarded`, the host's `fwd_cnt` after a handler's backlog; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
