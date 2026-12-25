# crates/emu-x86soft: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A machine of software x86-64 CPUs (#4827, docs/design/x86-translator.md sections 5 and 8). One vCPU, in the interpreter or in translated code.
`idle.rs`, `link.rs`, `mailbox.rs`, `smc.rs` and `smp.rs` are empty, for the piece that owns each.

- `check.rs` (`EMU_X86_CHECK=1`: each block interpreted too, and compared)
- `count.rs` (`EMU_X86_COUNT=1`: how blocks end, and what is interpreted and why)
- `idle.rs` (`hlt`: waiting for an interrupt or the timer)
- `irq.rs` (a vCPU's local APIC, what others leave for it, its request word, and the interrupt it takes next)
- `lib.rs` (`Machine` with its `Config`, the `Board` and `Clock` it is given, `Message`, `End` and `Counters`)
- `link.rs` (finding the next block and linking to it)
- `mailbox.rs` (interrupts between vCPUs, without locks)
- `mmu.rs` (`Bus`, all an instruction reaches: the interpreter's TLB, page walks, RAM, the board and the APIC's registers)
- `mmu/replay.rs` (tests only: a boot's questions to the TLB and the shortcuts, asked again)
- `smc.rs` (code that changes: watched pages and device writes)
- `smp.rs` (several vCPUs: startup, exclusive steps, more vCPUs than CPUs)
- `time.rs` (the TSC, the local APIC timer's ticks, and the thread that rings a running vCPU when its timer is due)
- `translate.rs` (`Vcpu::translated`: finding and making blocks, the area's TLB, and each way out of translated code)
- `vcpu.rs` (one vCPU's loop)
