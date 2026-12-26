# crates/emu-x86dec: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

x86 decoding for simee's own CPU translator (#4827): `iced-x86` behind the small form an interpreter
(#4833) and a code generator (#4836) need, with what a CPU does around decoding.
docs/research/x86-coverage.md has why this decoder, which instructions a guest executes and the CPU model.

- `insn.rs` (`Insn`: form, operands, flags, control flow; `Operand` and `Mem`, one shape for every memory form with its address arithmetic; `Flags` in RFLAGS' layout; `Uses`, what it reads and writes)
- `lib.rs` (`decode` from up to 15 bytes, the code size `Mode`, and the `Fault`s: more bytes needed, #UD, not offered, too long)
- `model.rs` (`Model`: the CPUID features the guest is offered; `Model::ANDROID`, x86-64-v2; an instruction it lacks is #UD or the older one with the same bytes)
- `tests.rs` (unit tests, random bytes included)

Outside `src/`: `tests/agree.rs` compares it with a second decoder (`tests/second/`, yaxpeax-x86) over
every opcode, prefix and addressing form; `examples/x86_coverage/` counts what a guest executes from
QEMU's log (`qemu_log.rs`), puts runs side by side (`table.rs`) and counts files statically (`elf.rs`);
`scripts/bench/x86-coverage.sh` runs it.
