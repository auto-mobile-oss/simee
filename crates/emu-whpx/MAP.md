# crates/emu-whpx: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Windows only (`#![cfg(windows)]`), the x86_64 Windows backend's `unsafe` (#247). `lib.rs`: `Api` (`winhvplatform.dll` and `winhvemulation.dll` looked up at runtime, so a host without the optional feature gets `Error::Unavailable`, never a loader failure), `available`, `Config` and `Partition` (processor count, local APIC mode, extended exits, the CPUID exit list and exception bitmap set before setup; GPA mappings, and `map_ram`, the safe one that keeps an `emu_hvf::GuestRam` alive as long as the partition; `request_interrupt`), `Vcpu` (run, cancel). Design: `docs/design/x86-machine-model.md`.

- `emulate.rs`: the platform's instruction emulator behind `Vcpu::emulate_mmio` and `Vcpu::emulate_io`: an MMIO exit's width and value, string port instructions.
- `exit.rs`: `Exit`, decoded from the run's exit context (port I/O, unmapped memory, HLT, interrupt window, CPUID, MSR, exceptions, APIC EOI), and the completions that write results and move `rip` (`complete_io`, `complete_cpuid`, `complete_msr`, `apply_policy`).
- `guest_tests.rs`: tests only: guests entered straight into long mode that exercise port I/O, MMIO, interrupt injection and CPUID on a host with the platform.
- `policy.rs`: the CPUID and MSR policy (`cpuid_policy`, `msr_read_policy`, `CPUID_EXIT_LEAVES`), pure functions.
- `probe.rs`: `probe`, what `doctor` and Android setup read without elevation (#3671): the DLLs load, the hypervisor runs (the platform's answer, else CPUID's hypervisor bit), a one-processor partition created and deleted, `PF_VIRT_FIRMWARE_ENABLED`, and Component Based Servicing's `RebootPending` key; `sim_core::whpx::classify` turns it into one of four states.
- `regs.rs`: `Register`, `Value`, `Segment`, `Table`, `GpRegs`, `LongMode` and the register get/set calls, the 64-bit entry state and the interrupt-window request.
