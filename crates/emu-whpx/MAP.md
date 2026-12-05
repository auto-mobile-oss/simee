# crates/emu-whpx: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Windows only (`#![cfg(windows)]`), the x86_64 Windows backend's `unsafe` (#247): `Api` (`winhvplatform.dll` looked up at runtime, so a host without the optional feature gets `Error::Unavailable`, never a loader failure), `available`, `Partition` (processor count, local APIC mode, setup, GPA mappings), `Vcpu` (run, cancel) and its `Exit`s. Skeleton: registers and interrupt injection come with the first boot. Design: `docs/design/x86-machine-model.md`.


