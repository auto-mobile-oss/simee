# crates/emu-gicv3: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

An Arm GICv3 and the arm64 generic timer for a software CPU, every register of which the guest writes, with no I/O, no
clock and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it (docs/verification.md). Its
caller keeps one `Distributor`, and one `Cpu` and one `GenericTimers` per vCPU.

- `bank.rs` (`Bank`: the state of 32 interrupts behind one word of each per-interrupt register, `pending`, `set_line`, and the search for the highest priority one)
- `cpuif.rs` (`Cpu`: the `ICC_*` registers as `IccReg`, what to signal, `acknowledge`, `end_of_interrupt` and `deactivate`, and the timers' PPI lines)
- `distributor.rs` (`Distributor`: the GICD frame, the SPIs, their lines and routing)
- `lib.rs` (the crate's documentation and constants)
- `redistributor.rs` (`Cpu`'s two GICR frames: `gicr_read` and `gicr_write`)
- `sgi.rs` (`Sgi`: what a write of `ICC_SGI1R_EL1` or `ICC_SGI0R_EL1` sends, and to whom)
- `tests.rs` (unit tests: the registers a Linux guest touches, priorities and EOI, SGIs, the timers)
- `timer.rs` (`Timer` and `GenericTimers`: `CNTV_*` and `CNTP_*` over the caller's count, their interrupt lines and when they rise)
