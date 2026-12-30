# crates/emu-x86run: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The host side of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1, 2, 4 and 8):
x86-64 Linux only, and the one crate of it that has `unsafe`. `emu-x86gen`'s crate description is the
contract with the code that runs here.

- `apart.rs` (whether the host's CPUs' counters are apart, found out by passing the counter from each to each)
- `area.rs` (`Area`, a vCPU's state, views, TLBs, page numbers and jump caches, and `Remote`, what other threads may ask of it)
- `code.rs` (`CodeMemory`, the code cache's two mappings, patching a jump and `serialize`)
- `counter.rs` (`Counter`: the host's TSC and how fast it counts, or a clock where it isn't steady)
- `doorbell.rs` (`Doorbell`: the request word, and sleeping on it without missing a request)
- `elsewhere.rs` (the same names on every other host, where the constructors answer `Unavailable`)
- `enter.rs` (`Area::run` and `resume`: the entry, the stubs a block calls, and making the state exact again)
- `fault.rs` (the signal handler: host faults that are the guest's, a full return stack, and passing on the rest)
- `flags.rs` (the six arithmetic flags from a point's record)
- `held.rs` (which slots of a vCPU's tables hold what, so that an invalidation goes to those and scans nothing; why code here may use vector registers)
- `lib.rs` (`Error`, `Left`, `Blocks`)
- `link.rs` (what an unlinked exit asks for, and the stack of return addresses: not built yet)
- `ram.rs` (`Memory` and `HostPage`, guest physical memory)
- `random.rs` (`rdrand` and `rdseed`: one number from the host's instruction, or none, for the guest's)
- `second.rs` (the second TLB, 4 ways of 1,024 sets, or 4,096 once a guest needs them, which the miss stub probes)
- `sys.rs` (mappings, `memfd_create`, `membarrier`)
- `vector.rs` (`Vector`: one SSE, MMX or x87 instruction for the interpreter, in a stub on the real CPU)
