# crates/emu-x86cache: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The bookkeeping of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 3, 4 and 8).

- `books.rs` (what the cache's lock guards: which chunk is next, each chunk's blocks and exits, the lists of links and of a page's blocks, block and page numbers)
- `cache.rs` (`Cache`: finding, publishing, linking and forgetting blocks; `Room`: a vCPU's own chunk, where it stores code without the lock; `Watched`, `Settling`, `Source`: the steps of a translation, in order)
- `grace.rs` (`Grace`, `Inside`, `Waiting` and `Exclusive`: which vCPUs may be in translated code, and waiting until none is)
- `host.rs` (`Host` and `Patch`: what the cache asks of the memory that holds the code)
- `index.rs` (which block's code is where, its points and its page's number, for each chunk: read without a lock by who is in it, filled in without one by the chunk's vCPU)
- `lib.rs` (what is exported, and a vCPU's loop in short)
- `lines.rs` (which lines of RAM hold code, and which pages may have write tags; read without a lock)
- `once.rs` (which lines each vCPU may be storing to without a write tag, beside code in the same page)
- `speed.rs` (measurements, ignored)
- `stress.rs` (what translating costs with 1 to 16 vCPUs at once, ignored)
- `table.rs` (the hash table lookups read without a lock)
- `tests.rs` (the cache against a slow model, and real threads over the whole of it)
- `waited.rs` (`waited`: how long the calling thread has waited for grace periods, exclusive steps and the cache's lock)
