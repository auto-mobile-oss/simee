# crates/emu-gfxstream: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`stream_renderer_*` FFI (macOS `.dylib`, Linux `.so`, Windows `.dll`); `elf.rs`, `macho.rs` and `pe.rs` list what to preload; `loader.rs` is `dlopen`/`dlsym` on unix and `LoadLibraryExW`/`GetProcAddress` on Windows; `examples/renderer_caps.rs` checks a renderer.

`exports.txt` is the fork's `simee/exports.txt` with its provenance; `tests/exports.rs` checks it against the names `src/lib.rs` looks up (#3098).
