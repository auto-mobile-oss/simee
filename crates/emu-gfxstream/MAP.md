# crates/emu-gfxstream: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`stream_renderer_*` FFI (macOS `.dylib`, Linux `.so`, Windows `.dll`); `elf.rs`, `macho.rs` and `pe.rs` list what to preload; `loader.rs` is `dlopen`/`dlsym` on unix and `LoadLibraryExW`/`GetProcAddress` on Windows; `examples/renderer_caps.rs` checks a renderer.

`exports.txt` is the fork's `simee/exports.txt` with its provenance; `tests/exports.rs` checks it against the names `src/lib.rs` and `src/gl_channel.rs` look up (#3098).

- `channel.rs` (the renderer's own GLES stream channel for API 29 and 30 guests whose encoder talks over the goldfish `opengles` pipe)
- `device.rs` (which Vulkan device the renderer draws on and how it shares memory, read from the renderer's log, and why a guest can't draw on one (#4031, #4159))
- `direct.rs` (memory the guest maps at an address it picks: the VM functions the renderer lacks a C API for, and the freed blocks it waits to hear of (#5317))
- `fake.rs` (feature `testing`: a `Renderer` on a function table that only keeps the books of contexts, resources and ring threads, for `simee-emu-vmm`'s GPU device tests)
- `gl_channel.rs` (the same connections on every other host, through the C functions of simee's own renderer, for API 29 to 32 guests (#6013))
- `metal.rs` (the `-gpu metal` present path (#356, docs/research/metal-present.md): a frame copied on the GPU from the renderer's color buffer into an IOSurface)
- `metal4.rs` (keeps KosmicKrisp from the shared events a Metal 4 queue can't signal (#5215, docs/research/metal4-events.md))
- `shm.rs` (macOS: the renderer's shared memory has no name, so none of it outlives the process (#5219))
