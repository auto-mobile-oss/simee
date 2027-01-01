# crates/emu-a64run: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The host side of simee's own arm64 CPU translator (#6235): arm64 Linux and macOS hosts, elsewhere `Translator::new`
answers `Unavailable`. The one crate of the translator with `unsafe`.

- `cache.rs` (the code cache the vCPUs share: regions and chunks, the index of blocks, links, eviction and the pins that say when a region may be written again)
- `code.rs` (the code cache's memory, `MAP_JIT` or two mappings of a memory file, and the vCPU's area)
- `counts.rs` (what is left to the interpreter by kind of instruction, and why the TLB and code cache are emptied)
- `elsewhere.rs` (the same names on every other host)
- `lib.rs` (`Translator`: one vCPU's lookups of blocks, its software TLB's misses, invalidation, and the interpreter for the rest)
- `table.rs` (the block index's hash table: readers take no lock, a seqlock on each slot)
- `tests.rs` (translated code against the interpreter, and a speed measurement, ignored)
