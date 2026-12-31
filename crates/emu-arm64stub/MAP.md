# crates/emu-arm64stub: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Native arm64 user code without KVM (simee#6234, docs/design/arm64-translator.md "Native user code"): a
stub process that runs guest EL0 code, and the supervisor's side of it, which `emu-vmm`'s `hv/soft_arm` uses. The layout, the filters and the parsers build and
are tested on every host; running a stub needs arm64 Linux, and the `unsafe` is there.

- `asm.rs` (the stub itself and the guest payloads the tests run, in assembly: init, the forker's and mapper's loops, a vCPU thread's start)
- `bpf.rs` (seccomp filters as data: rules of argument conditions compiled to classic BPF, and an evaluator for tests)
- `demo.rs` (a small kernel that answers a static program's system calls and page faults: the gate's program)
- `elf.rs` (the stub's own ELF file, and reading a static arm64 program)
- `filter.rs` (the three filters: what a guest thread, the mapper and the forker may ask the host)
- `layout.rs` (where everything is in the stub's region, the request page and a vCPU's mailbox)
- `regs.rs` (a stopped thread's registers, vector ones included, clearing what a guest must not put in `pstate`, and the features a guest is told of)
- `stub.rs` (`Ram` and `Stub`: starting and forking a stub, events, replies, mappings, kicks and recovery)
