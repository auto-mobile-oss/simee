# crates/emu-x86soft: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

A machine of software x86-64 CPUs (#4827, docs/design/x86-translator.md sections 5 and 8), in the interpreter or in translated code.
`link.rs` is empty, for the piece that owns it.

- `check.rs` (`EMU_X86_CHECK=1`: each block interpreted too, and compared)
- `count.rs` (`EMU_X86_COUNT=1`: how blocks end, and what is interpreted and why)
- `idle.rs` (`Spin`: a vCPU that waits for another gives up its CPU)
- `irq.rs` (a vCPU's local APIC and the interrupt it takes next, and sending to others)
- `lib.rs` (`Machine` with its `Config`, the `Board` and `Clock` it is given, `Message`, `End` and `Counters`)
- `link.rs` (finding the next block and linking to it)
- `mailbox.rs` (what others leave for a vCPU, without locks: `Mail`, its `Address`, and the `Bell` with the request word and the sleep on it)
- `mmu.rs` (`Bus`, all an instruction reaches: the interpreter's TLB, page walks, RAM, the board and the APIC's registers)
- `mmu/known.rs` (`EMU_X86_CHECK`: every page a vCPU has found and no instruction dropped, for both engines)
- `mmu/leaf.rs` (a page, and what an access asks of it, in the bits of a table entry: one comparison for the walk's rules)
- `mmu/shortcuts.rs` (the last tables and the large pages at hand, so that most misses need no walk)
- `mmu/tlb.rs` (the interpreter's TLB, a table for each size of page)
- `passed.rs` (`EMU_X86_CHECK=N`: which blocks had their N checked runs, and on which vCPUs, so that no link leads past a check)
- `smc.rs` (code that changes: stores beside code and to it, and device writes)
- `smp.rs` (`Orders`: NMI, INIT and startup IPIs in their order, and what they do to the registers)
- `spent.rs` (`Spent`: where a vCPU's time goes, by `Part`; the hot parts only with `EMU_X86_COUNT=1`)
- `tear.rs` (with the `tear` feature: a vCPU's loop around its mailbox step by step, for `tear/src/x86smp.rs`)
- `time.rs` (the TSC, the local APIC timer's ticks, and the thread that rings a running vCPU when its timer is due)
- `translate.rs` (`Vcpu::translated`: finding and making blocks, the area's TLB, and each way out of translated code)
- `vcpu.rs` (one vCPU's loop)
