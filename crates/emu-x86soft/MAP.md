# crates/emu-x86soft: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A machine of software x86-64 CPUs (#4827, docs/design/x86-translator.md sections 5 and 8). Not built yet:
`Machine::new` says so, and all modules but `lib.rs` are empty, for the piece that owns each.

- `idle.rs` (`hlt`: waiting for an interrupt or the timer)
- `irq.rs` (the local APICs, and interrupts taken between blocks)
- `lib.rs` (`Machine` with its `Config`, the `Board` and `Clock` it is given, `Message`, `End` and `Counters`)
- `link.rs` (finding the next block and linking to it)
- `mailbox.rs` (interrupts between vCPUs, without locks)
- `mmu.rs` (TLB misses, page walks, and the interpreter's memory)
- `smc.rs` (code that changes: watched pages and device writes)
- `smp.rs` (several vCPUs: startup, exclusive steps, more vCPUs than CPUs)
- `time.rs` (the TSC and the timers)
- `vcpu.rs` (one vCPU's loop)
