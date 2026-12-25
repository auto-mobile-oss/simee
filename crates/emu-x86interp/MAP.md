# crates/emu-x86interp: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The interpreter of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 7 and 8).
Not built yet: each group of instructions is a module with an empty `step`, for the piece that owns it.

- `access.rs` (what the groups share: registers by width, operands, segment, canonical and alignment checks, the `Stack` pointer of an instruction that pushes or pops, near branch targets, the TSS's port permissions)
- `alu.rs` (integer arithmetic, logic, shifts, multiply and divide, bit tests)
- `atomic.rs` (read-modify-write under `lock`: `xadd`, `cmpxchg`, `cmpxchg8b` and `cmpxchg16b`, `xchg` with memory)
- `deliver.rs` (`deliver`: exceptions and interrupts through the IDT)
- `flow.rs` (jumps, calls, returns, `setcc`, `cmovcc` and `loop`)
- `lib.rs` (`Env`, what an instruction reaches outside the registers; `step`, which asks each group in turn)
- `mov.rs` (moves, extensions, `lea`, the stack)
- `msr.rs` (`rdmsr`, `wrmsr`, `rdtsc`, `rdtscp`, `cpuid`)
- `segment.rs` (segment loads, far transfers, descriptor tables, `swapgs` and the FS and GS bases)
- `string.rs` (`movs`, `stos`, `cmps`, `scas`, `lods`, `ins` and `outs`, a page at a time)
- `system.rs` (control and debug registers, `hlt`, `cli` and `sti`, ports, TLB invalidation, `syscall` and `iret`)
- `vector.rs` (SSE, MMX and x87: the memory operand around `Env::vector`, `fxsave`)

Outside `src/`: `tests/model.rs` holds the guest's CPUID (`emu-x86cpu`) against the decoder's model, both ways.
