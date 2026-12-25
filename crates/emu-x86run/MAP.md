# crates/emu-x86run: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The host side of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1, 2, 4 and 8):
x86-64 Linux only, and the one crate of it that will have `unsafe`. Not built yet: nothing can be made, and
the constructors say so.

- `area.rs` (`Area`, a vCPU's state, TLB and jump cache, and `Remote`, what other threads may do to it)
- `code.rs` (`CodeMemory`, the code cache's two mappings)
- `enter.rs` (`Area::run`, into translated code, and `Left`, why it stopped)
- `fault.rs` (host signals that are the guest's faults: a division, an SSE exception, a misaligned operand)
- `lib.rs` (`Error`)
- `link.rs` (what an unlinked exit asks for, and the stack of return addresses)
- `ram.rs` (`Memory` and `HostPage`, guest physical memory)
- `vector.rs` (stubs that run one SSE, MMX or x87 instruction for the interpreter)
