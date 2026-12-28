# crates/emu-libset: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

What a loader of Android's native libraries keeps track of (#5573), as data: it says what comes next, and its caller
maps files and calls code. Each rule cites the place in AOSP it was read from. `emu-elfload` uses it.

- `lib.rs` (the names, how a load goes from call to call, where this differs from Android, and `Bug`, the mistakes that the Tear models plant)
- `linker.rs` (bionic's part: needed libraries breadth first, one library for a file under any name, scopes, the order of linking and of initializers, cycles and loads inside initializers, whose an address is, and a failed load that leaves nothing)
- `registry.rs` (ART's part: `Libraries`, a request by path and class loader, who runs `JNI_OnLoad` and who waits for it, one that failed, threads that would wait for each other, and which class loader `FindClass` asks)
- `speed.rs` (ignored: what the lookups cost with up to 2,000 libraries and 400,000 symbols, beside a linear search)
- `tests.rs` (unit tests)
- `threads.rs` (a thread's end: `thread_local`s, cleanup handlers, four rounds of keys, and the block last; keys that are deleted and made again)
