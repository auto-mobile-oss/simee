# crates/emu-x86gen: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The code generator of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1 to 3
and 8): guest code in, host bytes out, run nowhere here. 64-bit code only. Not built yet: `group.rs`, which is
empty, for the piece that owns it. `crates/emu-x86run/tests/generated.rs` runs what it makes
against the interpreter.

- `alu.rs` (integer arithmetic, logic, shifts, multiply and divide)
- `emit.rs` (host instructions as bytes, labels and the block being built)
- `flags.rs` (where the guest's flags are at each host instruction, and how a check keeps or restores them)
- `flow.rs` (branches, calls and the ends of blocks)
- `group.rs` (one TLB check for several accesses off one register)
- `lib.rs` (`Key`, `Unit` with its exits and fault points, `generate`, and `area`: a vCPU's area as generated code sees it)
- `link.rs` (the forms of an exit: polls, page numbers, `call` and `ret`)
- `mem.rs` (memory operands: the TLB check, its slow path and the kept stack entry)
- `regs.rs` (which host register holds each guest register, and the scratch ones)
- `tests/` (the area's layout, golden bytes, the rules of the contract over every form, and what code is made of)
- `vector.rs` (SSE, MMX and x87 instructions: which are emitted as they are, what they do to memory and flags, and which can fault)
