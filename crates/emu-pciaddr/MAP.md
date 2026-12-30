# crates/emu-pciaddr: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

What a guest's PCI access names, for every address, offset and width it picks, with no I/O and no
dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). `emu-vmm`'s `devices::pci`, `virtio::pci` and `x86::layout` hold the
registers and index them with what it returns.

- `lib.rs` (`config_target`, the function a config address selects; `config_byte`, `device_byte` and `merge` for config space; `msix_byte` for the MSI-X table and pending bits; `doorbell`; `slot_bars`, where a slot's BARs go; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
