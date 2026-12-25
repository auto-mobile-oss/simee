# crates/emu-x86cache: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and 8).
Not built yet: lookups find nothing and the rest panics.

- `cache.rs` (`Cache`: the blocks, their links and the guest lines they came from)
- `grace.rs` (`Grace` and `Exclusive`: which vCPUs may be in translated code, and waiting until none is)
- `host.rs` (`Host` and `Patch`: what the cache asks of the memory that holds the code)
- `lib.rs` (what is exported)
