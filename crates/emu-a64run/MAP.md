# crates/emu-a64run: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The host side of simee's own arm64 CPU translator (#6235): arm64 Linux and macOS hosts, elsewhere `Translator::new`
answers `Unavailable`. The one crate of the translator with `unsafe`.

- `code.rs` (the code cache's memory, `MAP_JIT` or two mappings of a memory file, and the vCPU's area)
- `counts.rs` (what is left to the interpreter by kind of instruction, and why the TLB and code cache are emptied)
- `elsewhere.rs` (the same names on every other host)
- `lib.rs` (`Translator`: blocks, links, the software TLB's misses, invalidation, and the interpreter for the rest)
- `profile.rs` (`EMU_ARM_TRANSLATE_PROFILE`: how often translated code comes out and the host time each way out costs)
- `tests.rs` (translated code against the interpreter, and a speed measurement, ignored)
