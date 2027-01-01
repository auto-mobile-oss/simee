# crates/emu-sparse: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

hole punching (`punch_hole`, `is_unsupported`), `private_bytes` (what deleting a file frees on APFS: `getattrlist`) and `zero_runs`/`compact` (finding and punching an image's zero runs, for `tooling_cleanup`) for `emu-sdk`'s sparse unpack and `emu-vmm`'s disks: rustix's `fallocate` on Linux, `fcntl(F_PUNCHHOLE)` on macOS, `FSCTL_SET_SPARSE` + `FSCTL_SET_ZERO_DATA` on Windows (`windows.rs`, which also has `file_id`, a file's volume and index, for `sim_core::hostfs`).

- `compress.rs`: files with macOS's file system compression (`com.apple.decmpfs` or the resource fork, LZFSE blocks, `UF_COMPRESSED`), whole or in parts, and whether a folder's volume has it, for `sim-apple-tooling`'s `xip`; tests in `compress_tests.rs`
- `compress_tests.rs`: `compress`'s tests
- `macos.rs` (macOS's hole punch (`fcntl(F_PUNCHHOLE)`), a file's private size (`getattrlist`), its compressed flag (`fchflags`) and the system's LZFSE encoder: the crate's only `unsafe` blocks on macOS)
