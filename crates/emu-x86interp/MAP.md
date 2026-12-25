# crates/emu-x86interp: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The interpreter of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 7 and 8).
The integer core and the system instructions are built; SSE, MMX and x87 are a module with an empty `step`, for the piece that owns it.

- `access.rs` (what the groups share: registers by width, operands, segment, canonical and alignment checks, the `Stack` pointer of an instruction that pushes or pops, near branch targets, the TSS's port permissions)
- `alu.rs` (integer arithmetic, logic, shifts, multiply and divide, bit tests, decimal adjustment, flag instructions)
- `atomic.rs` (`xchg`, `xadd`, `cmpxchg`, `cmpxchg8b` and `cmpxchg16b`, under `lock` or not)
- `deliver.rs` (`deliver`: exceptions, interrupts and NMIs through the IDT of each mode, and two faults at once)
- `flow.rs` (jumps, calls, returns, `setcc`, `cmovcc`, `loop`, `bound` and `ud2`)
- `lib.rs` (`Env`, what an instruction reaches outside the registers; `step`, which asks each group in turn)
- `mov.rs` (moves, extensions, `lea`, the stack, no-ops, fences and hints)
- `msr.rs` (`rdmsr`, `wrmsr`, `rdtsc`, `rdtscp`, `rdpmc`, `cpuid`)
- `segment.rs` (segment loads, far transfers and call gates, what a task switch checks before it, the TSS's stacks, descriptor tables, `swapgs` and the FS and GS bases)
- `string.rs` (`movs`, `stos`, `cmps`, `scas`, `lods`, `ins` and `outs`, a page at a time)
- `system.rs` (control and debug registers, `hlt`, `cli` and `sti`, ports, TLB invalidation, `syscall` and `iret`)
- `tests.rs` (unit tests: a memory with planted faults, and modules beside it for each group and for small programs)
- `turn.rs` (`turn`: fetch, decode, run and deliver, with single steps and hardware breakpoints; when an interrupt or NMI may be delivered)
- `undefined.rs` (`undefined_flags` and its kin: what the manual leaves undefined, for the comparison with a real CPU)
- `vector.rs` (SSE, MMX and x87: which exception comes first, the memory operand around `Env::vector`, moves, and saving and loading the state)

Outside `src/`: `tests/speed.rs` measures an instruction (ignored: a release build), `tests/model.rs` holds the guest's CPUID (`emu-x86cpu`) against the decoder's model, both ways.
